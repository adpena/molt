from __future__ import annotations

from collections.abc import (
    Callable,
    Collection,
    Mapping,
    MutableMapping,
    Sequence,
    Set as AbcSet,
)
import contextlib
from dataclasses import dataclass, replace
import errno
import os
from pathlib import Path
import signal
import select
import subprocess
import sys
import time
import threading
from typing import TYPE_CHECKING, Any, Literal, Self, TypeAlias, get_args

if TYPE_CHECKING:
    from tools.memory_guard_core.worker_peaks import WorkerPeakSummary
    from tools.win_job import WindowsJobCleanup

from molt import process_model as _process_model
from tools.memory_guard_core.cargo_quarantine import CargoIncrementalQuarantine
from tools.memory_guard_core.common import utc_timestamp as _utc_timestamp
from tools.memory_guard_core.memory_limits import ResolvedMemoryLimits
from molt.windows_process_snapshot import (
    WindowsProcessSnapshotRow,
)

from molt import host_capacity

ROOT = Path(__file__).resolve().parents[2]
MAX_TERMINATION_PID_FANOUT = 128


def signal_payload(sig: int) -> dict[str, int | str]:
    try:
        name = signal.Signals(sig).name
    except ValueError:
        name = str(sig)
    return {"signal": int(sig), "name": name}


def term_signal_payload() -> dict[str, int | str]:
    return signal_payload(signal.SIGTERM)


def fallback_kill_signal() -> int:
    return getattr(signal, "SIGKILL", signal.SIGTERM)


def fallback_kill_signal_payload() -> dict[str, int | str]:
    return signal_payload(fallback_kill_signal())


ProcessSample = _process_model.ProcessSample
ProcessIdentity = _process_model.ProcessIdentity
ProcessTreeTracker = _process_model.ProcessTreeTracker
RssViolation = _process_model.RssViolation


@dataclass(frozen=True, slots=True)
class RootGroupAbsence:
    """A kernel observation of one absent group, never an empty host table."""

    pgid: int

    @classmethod
    def observe(cls, pgid: int) -> Self | None:
        if os.name != "posix" or pgid <= 0:
            return None
        try:
            os.killpg(pgid, 0)
        except ProcessLookupError:
            return cls(pgid)
        except OSError:
            # Permission refusal and an unavailable probe prove no absence.
            pass
        return None


TerminalProcessObservation: TypeAlias = Mapping[int, ProcessSample] | RootGroupAbsence
process_identity = _process_model.process_identity
process_identity_has_creation_marker = (
    _process_model.process_identity_has_creation_marker
)


@dataclass(frozen=True, slots=True)
class GuardSamplingTelemetry:
    attempts: int
    successes: int
    transient_failures: int
    first_transient_failure_at: str | None = None
    last_transient_failure_at: str | None = None
    last_transient_error: str | None = None
    source: str = "unknown"
    wall_time_s: float = 0.0
    cpu_time_s: float = 0.0
    max_wall_time_s: float = 0.0
    max_cpu_time_s: float = 0.0
    process_rows: int = 0
    max_process_rows: int = 0
    observer_wall_time_s: float = 0.0
    observer_cpu_time_s: float = 0.0
    # None when either time is not positive: the share is unmeasurable.
    observer_cpu_duty_cycle: float | None = None

    @property
    def enforcement_complete(self) -> bool:
        """Whether every scheduled memory-enforcement observation succeeded."""

        return self.transient_failures == 0 and self.attempts == self.successes


GuardInfrastructurePhase: TypeAlias = Literal[
    "temporary_artifact_custody",
    "rss_trip_evidence",
    "output_capture",
    "build_lock_wait",
]
_INFRASTRUCTURE_FAILURE_PHASES = frozenset(get_args(GuardInfrastructurePhase))


@dataclass(frozen=True, slots=True)
class GuardInfrastructureFailure:
    phase: GuardInfrastructurePhase
    details: tuple[str, ...]

    def __post_init__(self) -> None:
        if (
            type(self.phase) is not str
            or self.phase not in _INFRASTRUCTURE_FAILURE_PHASES
            or type(self.details) is not tuple
            or not self.details
            or any(
                type(detail) is not str or not detail.strip() for detail in self.details
            )
        ):
            raise ValueError("invalid guard infrastructure failure")

    @classmethod
    def from_payload(cls, value: object) -> Self | None:
        if value is None:
            return None
        if (
            not isinstance(value, dict)
            or set(value) != {"phase", "details"}
            or type(value["phase"]) is not str
            or value["phase"] not in _INFRASTRUCTURE_FAILURE_PHASES
            or type(value["details"]) is not list
        ):
            raise ValueError("invalid guard infrastructure failure payload")
        return cls(phase=value["phase"], details=tuple(value["details"]))

    def json_payload(self) -> dict[str, object]:
        return {"phase": self.phase, "details": list(self.details)}


@dataclass(frozen=True, slots=True)
class GuardResult:
    returncode: int
    violation: RssViolation | None
    peak: RssViolation | None
    peak_total: RssViolation | None
    stdout: str | bytes
    stderr: str | bytes
    child_stderr: str | bytes | None
    timed_out: bool = False
    # Wall duration includes descendant closure and scratch retirement.
    elapsed_s: float | None = None
    # Direct-child exit observation; unavailable if no child exit was observed.
    child_elapsed_s: float | None = None
    # Guard overhead outside child execution, including setup and cleanup.
    cleanup_elapsed_s: float | None = None
    limit_at_violation: ResolvedMemoryLimits | None = None
    # The three largest trees under the root when a limit tripped.
    violation_trees: tuple[RssViolation, ...] = ()
    # The three largest trees under the root at the tree's peak.
    peak_trees: tuple[RssViolation, ...] = ()
    orphaned_process_groups: tuple[int, ...] = ()
    cargo_incremental_quarantine: CargoIncrementalQuarantine | None = None
    guard_signal: int | None = None
    child_process: GuardedChildProcess | None = None
    owned_process_identities: tuple[tuple[int, ProcessIdentity], ...] = ()
    termination_reports: tuple[GuardTerminationReport, ...] = ()
    sampling_telemetry: GuardSamplingTelemetry | None = None
    peak_job_commit_bytes: int | None = None
    windows_job_cleanup: WindowsJobCleanup | None = None
    temporary_artifacts: Mapping[str, object] | None = None
    child_returncode: int | None = None
    infrastructure_failure: GuardInfrastructureFailure | None = None
    cancelled: bool = False
    descendants_closed: bool = False
    # The largest pytest worker subtree and per-test peaks (worker_peaks.py).
    worker_peaks: WorkerPeakSummary | None = None
    # The output bound that ended the command, when silence ended it.
    output_stall_s: float | None = None
    child_cpu_seconds: float | None = None
    # A nested guard's memory stop (memory_guard.NESTED_STOP_ENV), when this
    # guard's child was that guard and this guard saw none of its own.
    nested_violation: Mapping[str, object] | None = None
    # Why a child that ran has no peak; None when it has one.
    peak_unknown: _process_model.PeakUnknown | None = None
    dropped_output_bytes: tuple[int, int] | None = None


ChildExitResourceUsage = _process_model.ChildExitResourceUsage


@dataclass(frozen=True, slots=True)
class GuardedLaunch:
    command: list[str]
    env: Mapping[str, str] | None
    pass_fds: tuple[int, ...] = ()
    close_fds: tuple[int, ...] = ()
    started_read_fd: int | None = None
    preexec_fn: Callable[[], None] | None = None


@dataclass(frozen=True, slots=True)
class GuardedChildProcess:
    pid: int
    pgid: int | None
    sid: int | None
    command: tuple[str, ...]
    started_at: str
    started_at_ns: int | None = None


@dataclass(frozen=True, slots=True)
class GuardTerminationAction:
    target_kind: str
    target_id: int
    signal: int | None
    signal_name: str | None
    result: str
    error: str | None = None


@dataclass(frozen=True, slots=True)
class GuardTerminationReport:
    reason: str
    started_at: str
    completed_at: str
    root_pid: int
    root_pgid: int | None
    root_sid: int | None
    grace_sec: float
    watched_pids: tuple[int, ...]
    protected_pgids: tuple[int, ...]
    escaped_pids: tuple[int, ...]
    remaining_pgids: tuple[int, ...]
    remaining_pids: tuple[int, ...]
    actions: tuple[GuardTerminationAction, ...]


@dataclass(frozen=True, slots=True)
class GuardTerminationDisposition:
    incomplete_actions: tuple[GuardTerminationAction, ...]
    completed_targets: frozenset[tuple[str, int]]


def termination_report_dispositions(
    reports: Sequence[GuardTerminationReport],
) -> tuple[GuardTerminationDisposition, ...]:
    """One completion authority for closure, incidents and cleaned-group claims.

    Preserve failed/skipped observations and remaining markers. Only a later
    terminal observation for the exact report/target resolves transient liveness.
    The separate owned-child handle can prove its direct root reaped across
    reports, but cannot erase failed/skipped custody or descendants' evidence.
    """
    final_root_handles: dict[int, tuple[int, int]] = {}
    for report_index, report in enumerate(reports):
        for index, action in enumerate(report.actions):
            if action.target_kind in {"process", "owned_child_handle"}:
                if (
                    action.target_kind == "process"
                    and action.target_id == report.root_pid
                    and action.result == "reaped"
                    and action.signal is None
                    and action.signal_name is None
                    and action.error is None
                ):
                    # A later owned-root reap corroborates the held handle;
                    # it is not a new sampled liveness/identity observation.
                    continue
                final_root_handles.pop(action.target_id, None)
                if (
                    action.target_kind == "owned_child_handle"
                    and action.target_id == report.root_pid
                    and action.result == "completed_or_missing"
                    and action.error is None
                    and action.target_id not in report.remaining_pids
                ):
                    final_root_handles[action.target_id] = (report_index, index)

    dispositions: list[GuardTerminationDisposition] = []
    for report_index, report in enumerate(reports):
        remaining = {("process", pid) for pid in report.remaining_pids} | {
            ("process_group", pgid) for pgid in report.remaining_pgids
        }
        last = {
            (action.target_kind, action.target_id): index
            for index, action in enumerate(report.actions)
        }

        def valid_action(action: GuardTerminationAction) -> bool:
            return (
                action.target_id > 0
                and action.error is None
                and (
                    action.target_kind in {"process", "process_group"}
                    or (
                        action.target_kind == "owned_child_handle"
                        and action.target_id == report.root_pid
                    )
                )
            )

        def terminal_exit(action: GuardTerminationAction) -> bool:
            return (
                valid_action(action)
                and action.target_kind in {"process", "process_group"}
                and action.result == "exited"
                and action.signal is None
                and action.signal_name is None
            )

        def reaped_root(action: GuardTerminationAction) -> bool:
            return (
                valid_action(action)
                and action.target_kind == "process"
                and action.target_id == report.root_pid
                and action.result == "reaped"
                and action.signal is None
                and action.signal_name is None
            )

        incomplete: list[GuardTerminationAction] = []
        for index, action in enumerate(report.actions):
            target = (action.target_kind, action.target_id)
            remaining_target = (
                "process"
                if action.target_kind == "owned_child_handle"
                else action.target_kind,
                action.target_id,
            )
            final_index = last[target]
            final = report.actions[final_index]
            later_exit = (
                final_index > index
                and remaining_target not in remaining
                and (
                    terminal_exit(final)
                    or (
                        valid_action(final)
                        and final.target_kind == "owned_child_handle"
                        and final.result == "completed_or_missing"
                    )
                )
            )
            later_root_handle = (
                action.target_kind == "process"
                and action.target_id == report.root_pid
                and remaining_target not in remaining
                and final_root_handles.get(action.target_id, (-1, -1))
                > (report_index, index)
            )
            if (
                not valid_action(action)
                or action.result == "failed"
                or action.result.startswith("skipped_")
            ):
                incomplete.append(action)
            elif action.result in {"still_live", "sent", "refused"}:
                if not later_exit and not (
                    action.result == "still_live" and later_root_handle
                ):
                    incomplete.append(action)
            elif action.result == "exited":
                if not terminal_exit(action):
                    incomplete.append(action)
            elif action.result == "reaped":
                if not reaped_root(action):
                    incomplete.append(action)
            elif action.result not in {"completed_or_missing", "missing"}:
                incomplete.append(action)

        incomplete_targets = {
            (action.target_kind, action.target_id) for action in incomplete
        }
        for kind, target_id in sorted(remaining - incomplete_targets):
            incomplete.append(
                _termination_action(
                    target_kind=kind,
                    target_id=target_id,
                    signum=None,
                    result="still_live",
                    error="termination report retains remaining target",
                )
            )
        incomplete_targets.update(remaining)
        completed = frozenset(
            target
            for target, index in last.items()
            if target not in incomplete_targets
            and (
                "process" if target[0] == "owned_child_handle" else target[0],
                target[1],
            )
            not in incomplete_targets
            and (
                terminal_exit(report.actions[index])
                or reaped_root(report.actions[index])
                or (
                    valid_action(report.actions[index])
                    and report.actions[index].result == "completed_or_missing"
                )
            )
        )
        dispositions.append(GuardTerminationDisposition(tuple(incomplete), completed))
    return tuple(dispositions)


@dataclass(frozen=True, slots=True)
class GuardOrphanCleanupResult:
    process_groups: tuple[int, ...] = ()
    termination_reports: tuple[GuardTerminationReport, ...] = ()


def _elapsed_seconds_from_ps(value: str) -> int | None:
    return _process_model.elapsed_seconds_from_ps(value)


def parse_process_table(text: str) -> dict[int, ProcessSample]:
    return _process_model.parse_process_table(text)


def parse_windows_process_snapshot_rows(
    rows: Sequence[WindowsProcessSnapshotRow],
) -> dict[int, ProcessSample]:
    return _process_model.parse_windows_process_snapshot_rows(rows)


def _sample_pgid(sample: ProcessSample) -> int:
    return _process_model.sample_pgid_or_pid(sample)


def _command_executable_name(command: str) -> str:
    return _process_model.command_executable_name(command)


def is_host_control_plane_process(sample: ProcessSample) -> bool:
    return _process_model.is_host_control_plane_process(sample)


def _ancestor_pids(
    samples: Mapping[int, ProcessSample],
    pid: int | None,
) -> set[int]:
    return _process_model.ancestor_pids(samples, pid)


def host_control_plane_ancestor_pids(
    samples: Mapping[int, ProcessSample],
    pid: int | None,
    *,
    include_self: bool = False,
) -> set[int]:
    return _process_model.host_control_plane_ancestor_pids(
        samples,
        pid,
        include_self=include_self,
    )


def has_host_control_plane_ancestor(
    samples: Mapping[int, ProcessSample],
    pid: int | None,
    *,
    include_self: bool = False,
) -> bool:
    return _process_model.has_host_control_plane_ancestor(
        samples,
        pid,
        include_self=include_self,
    )


def protected_process_group_ids(
    samples: Mapping[int, ProcessSample],
    *,
    self_pid: int | None = None,
    self_pgid: int | None = None,
    owned_pids: set[int] | None = None,
) -> _process_model.ProtectedProcessGroups:
    return _process_model.protected_process_group_ids(
        samples,
        self_pid=self_pid,
        self_pgid=self_pgid,
        owned_pids=() if owned_pids is None else owned_pids,
    )


def _root_pid_is_kill_eligible(
    samples: Mapping[int, ProcessSample],
    root_pid: int,
    *,
    protected_pgids: AbcSet[int],
    root_owned: bool,
) -> bool:
    return _process_model.root_pid_is_kill_eligible(
        samples,
        root_pid,
        protected_pgids=protected_pgids,
        root_owned=root_owned,
        current_pid=os.getpid(),
    )


def _current_protected_process_group_ids(
    samples: Mapping[int, ProcessSample],
    *,
    owned_pids: set[int] | None = None,
) -> _process_model.ProtectedProcessGroups:
    return protected_process_group_ids(
        samples,
        self_pid=os.getpid(),
        self_pgid=_safe_getpgrp(),
        owned_pids=owned_pids,
    )


def _filter_protected_watched_pids(
    samples: Mapping[int, ProcessSample],
    watched: set[int],
) -> set[int]:
    return _process_model.filter_protected_watched_pids(
        samples,
        watched,
        protected_pgids=_current_protected_process_group_ids(
            samples,
            owned_pids=set(watched),
        ),
        current_pid=os.getpid(),
    )


def _reported_protected_groups(
    samples: Mapping[int, ProcessSample],
    pids: Collection[int],
    *,
    root_pgid: int | None,
    protected_pgids: AbcSet[int],
) -> set[int]:
    """Return the protected groups among a termination's own groups.

    A termination report names the protection verdicts its decision depends
    on: the root group and the groups of the pids it owned by identity.
    Listing every protected host group decided every host group, which binds
    argv for every host row, on each termination (HF-368).
    """
    groups = {_sample_pgid(samples[pid]) for pid in pids if pid in samples}
    if root_pgid is not None:
        groups.add(root_pgid)
    return {pgid for pgid in groups if pgid in protected_pgids}


def descendant_pids(samples: Mapping[int, ProcessSample], root_pid: int) -> set[int]:
    return _process_model.descendant_pids(samples, root_pid)


def watched_pids(
    samples: Mapping[int, ProcessSample],
    root_pid: int,
    *,
    tracker: ProcessTreeTracker | None = None,
) -> set[int]:
    return _process_model.watched_pids(
        samples,
        root_pid,
        tracker=tracker,
        protected_pgids=_current_protected_process_group_ids(
            samples,
            owned_pids={root_pid},
        ),
    )


def peak_rss(
    samples: Mapping[int, ProcessSample],
    *,
    root_pid: int,
    watched: set[int] | None = None,
    tracker: ProcessTreeTracker | None = None,
) -> RssViolation | None:
    return _process_model.peak_rss(
        samples,
        root_pid=root_pid,
        watched=watched,
        tracker=tracker,
        protected_pgids=_current_protected_process_group_ids(
            samples,
            owned_pids={root_pid} | set(watched or ()),
        ),
    )


def total_rss(
    samples: Mapping[int, ProcessSample],
    *,
    root_pid: int,
    watched: set[int] | None = None,
    tracker: ProcessTreeTracker | None = None,
) -> RssViolation | None:
    return _process_model.total_rss(
        samples,
        root_pid=root_pid,
        watched=watched,
        tracker=tracker,
        protected_pgids=_current_protected_process_group_ids(
            samples,
            owned_pids={root_pid} | set(watched or ()),
        ),
    )


def find_rss_violation(
    samples: Mapping[int, ProcessSample],
    *,
    root_pid: int,
    max_rss_kb: int,
    max_total_rss_kb: int | None = None,
    watched: set[int] | None = None,
    tracker: ProcessTreeTracker | None = None,
) -> RssViolation | None:
    return _process_model.find_rss_violation(
        samples,
        root_pid=root_pid,
        max_rss_kb=max_rss_kb,
        max_total_rss_kb=max_total_rss_kb,
        watched=watched,
        tracker=tracker,
        protected_pgids=_current_protected_process_group_ids(
            samples,
            owned_pids={root_pid} | set(watched or ()),
        ),
    )


def _rusage_maxrss_kb(rusage: object) -> int | _process_model.PeakUnknown:
    raw = int(getattr(rusage, "ru_maxrss", 0) or 0)
    if raw <= 0:
        return _process_model.PeakUnknown.MAXRSS_ABSENT
    if sys.platform == "darwin":
        return max(1, raw // 1024)
    if sys.platform == "linux":
        # exec retains the old mm's peak in wait4 rusage, including a shared
        # vfork mm. A parent VmHWM at reap bounds that inherited contribution.
        parent_peak = _process_model.linux_self_rss_high_water_kb()
        if parent_peak is None or raw <= parent_peak:
            return _process_model.PeakUnknown.MAXRSS_NOT_ABOVE_GUARD_PEAK
    return raw


def _child_exit_usage(usage: Any) -> ChildExitResourceUsage:
    """Attribute the sole wait4 observation, never global concurrent deltas."""
    max_rss = _rusage_maxrss_kb(usage)
    known = isinstance(max_rss, int)
    return ChildExitResourceUsage(
        max_rss_kb=max_rss if known else None,
        max_rss_unknown=None if known else max_rss,
        cpu_seconds=float(usage.ru_utime) + float(usage.ru_stime),
    )


class ChildExecutionClock:
    """High-resolution launch/resume-to-waiter observation, independent of sampling.

    The end stamp is a blocking wait's return observation, not a kernel exit
    timestamp; scheduler wake latency remains part of the measured interval.
    POSIX no-rlimit launch begins immediately before Popen; an rlimit child's
    own start pipe replaces that boundary. Windows starts at the resume syscall.

    ``exit_census`` is an optional process-table observation taken after the
    child exits and before its reap. Until that reap the child's PID stays
    reserved, and with it the process group and session the child leads, so
    the census sees exactly the live members of that group.
    """

    def __init__(
        self,
        proc,
        started: float,
        *,
        exit_census: Callable[[], Mapping[int, ProcessSample]] | None = None,
    ):
        self.proc = proc
        self.original_wait = proc.wait
        self.started = started
        self.finished = None
        self.usage = None
        self.error = None
        self.exit_census = exit_census
        self.exit_census_samples: Mapping[int, ProcessSample] | None = None
        self.exit_census_error: str | None = None
        # Set under ``reap_signal_lock`` when the guard SIGKILLs the reserved
        # group, or aborts its root alone; the exit census then drains
        # survivors before the reap.
        self.group_killed = False
        self.reserved_group_kills = 0
        self.done = threading.Event()
        self.usage_consumed = False
        self.posix_waitid = os.name == "posix" and all(
            hasattr(os, name)
            for name in ("wait4", "waitid", "WNOWAIT", "WEXITED", "P_PID", "WNOHANG")
        )
        self.posix_kqueue = (
            os.name == "posix"
            and not self.posix_waitid
            and all(
                hasattr(select, name)
                for name in (
                    "kqueue",
                    "kevent",
                    "KQ_FILTER_PROC",
                    "KQ_EV_ADD",
                    "KQ_EV_ONESHOT",
                    "KQ_NOTE_EXIT",
                    "KQ_EV_ERROR",
                )
            )
            and all(hasattr(os, name) for name in ("wait4", "WNOHANG"))
        )
        self.posix_reserved_wait = self.posix_waitid or self.posix_kqueue
        self.reap_signal_lock = (
            proc._waitpid_lock if self.posix_reserved_wait else threading.Lock()
        )
        if self.posix_reserved_wait:
            # Popen's owned signal methods and the sole reap commit share this
            # short critical section. The wait for exit NEVER holds this lock;
            # only the reap of a child already known to have exited does.
            proc.send_signal = self.send_signal
            proc._internal_poll = self._internal_poll
        proc._molt_child_clock = self
        # Popen polling/waiting must not race wait4 for the same child.
        proc.poll = self.poll
        proc.wait = self.wait
        threading.Thread(target=self._reap, name="molt-child-exit", daemon=True).start()

    def _reap(self):
        try:
            if self.posix_kqueue:
                self._wait_kqueue_exit()
            elif self.posix_waitid:
                # WNOWAIT leaves an exited child unreaped: the PID remains
                # reserved until the atomic reap/status publication below.
                getattr(os, "waitid")(
                    getattr(os, "P_PID"),
                    self.proc.pid,
                    getattr(os, "WEXITED") | getattr(os, "WNOWAIT"),
                )
                finished = time.perf_counter()
                self._take_exit_census()
                with self.reap_signal_lock:
                    try:
                        _, status, usage = getattr(os, "wait4")(
                            self.proc.pid, getattr(os, "WNOHANG")
                        )
                        if _ != self.proc.pid:
                            raise RuntimeError("reserved child exit was not reapable")
                        self.proc.returncode = os.waitstatus_to_exitcode(status)
                        self.finished = finished
                        self.usage = _child_exit_usage(usage)
                    except BaseException as exc:
                        self.error = exc
                        raise
            else:
                self.original_wait()
                self.finished = time.perf_counter()
        except BaseException as exc:
            self.error = exc
        finally:
            self.done.set()

    def _commit_reserved_exit(self, *, finished: float | None) -> bool:
        # Every actual reaping syscall and owned-PID signal shares this lock.
        with self.reap_signal_lock:
            try:
                pid, status, usage = getattr(os, "wait4")(
                    self.proc.pid, getattr(os, "WNOHANG")
                )
                if pid == 0:
                    return False
                if pid != self.proc.pid:
                    raise RuntimeError("unexpected owned child reap identity")
                self.proc.returncode = os.waitstatus_to_exitcode(status)
                self.finished = time.perf_counter() if finished is None else finished
                self.usage = _child_exit_usage(usage)
                return True
            except BaseException as exc:
                self.error = exc
                raise

    def _commit_exited_child(self, *, finished: float | None) -> None:
        """Reap a child whose exit is already certain, waiting until reapable.

        XNU posts NOTE_EXIT from proc_exit() before the process becomes a
        zombie, and EVFILT_PROC attach fails with ESRCH for a child that is
        exiting but not yet a zombie. In both windows ``wait4(WNOHANG)`` still
        returns 0, so only a blocking wait4 turns that exit evidence into a
        reap. The lock is held across it: the child can no longer run, and
        its exit must publish before any owned signal could reach a reused PID.
        """
        with self.reap_signal_lock:
            try:
                try:
                    pid, status, usage = getattr(os, "wait4")(self.proc.pid, 0)
                except ChildProcessError as exc:
                    raise ChildProcessError(
                        exc.errno,
                        f"owned child {self.proc.pid} exited but was reaped "
                        "outside its ChildExecutionClock; its exit status and "
                        "rusage are lost (another waiter called wait on it)",
                    ) from exc
                if pid != self.proc.pid:
                    raise RuntimeError("unexpected owned child reap identity")
                self.proc.returncode = os.waitstatus_to_exitcode(status)
                self.finished = time.perf_counter() if finished is None else finished
                self.usage = _child_exit_usage(usage)
            except BaseException as exc:
                self.error = exc
                raise

    def _wait_kqueue_exit(self):
        # CPython 3.12 macOS has kqueue but no os.waitid. Kqueue observes exit
        # without reaping, retaining the child's PID reservation until commit.
        # A child that already exited answers the attach with ESRCH, which is
        # the same exit evidence, so no reap ever precedes the exit census.
        queue = getattr(select, "kqueue")()
        try:
            event = getattr(select, "kevent")(
                self.proc.pid,
                filter=getattr(select, "KQ_FILTER_PROC"),
                flags=getattr(select, "KQ_EV_ADD") | getattr(select, "KQ_EV_ONESHOT"),
                fflags=getattr(select, "KQ_NOTE_EXIT"),
            )
            try:
                events = queue.control([event], 1, None)
            except OSError as exc:
                self._commit_after_exit_watch_error(exc)
                return
            finished = time.perf_counter()
            if any(int(item.ident) != self.proc.pid for item in events):
                raise RuntimeError("unexpected owned child exit notification")
            error_flag = getattr(select, "KQ_EV_ERROR")
            for item in events:
                if int(item.flags) & error_flag:
                    # kevent reports a changelist failure as an EV_ERROR event
                    # (errno in data) when the event list has room; it is not
                    # an exit notification.
                    code = int(item.data)
                    self._commit_after_exit_watch_error(
                        OSError(code, f"EVFILT_PROC registration failed: errno {code}")
                    )
                    return
            self._take_exit_census()
            self._commit_exited_child(finished=finished)
        finally:
            queue.close()

    def _commit_after_exit_watch_error(self, exc: OSError) -> None:
        if exc.errno == errno.ESRCH:
            # The unreaped child keeps its PID, so ESRCH means it has exited
            # or is exiting: certain exit evidence.
            finished = time.perf_counter()
            self._take_exit_census()
            self._commit_exited_child(finished=finished)
            return
        # Exit is uncertain, so no census: a reap here may take the PID
        # reservation with it, and closure stays with parentage custody.
        if self._commit_reserved_exit(finished=None):
            return
        raise exc

    def _take_exit_census(self) -> None:
        """Observe the process table while the exited child is still unreaped.

        After the guard SIGKILLs the root's group, a member forked while that
        signal landed can survive it (XNU: 2 of 235 cancellations of a forking
        root, 2026-12-05). The unreaped root still reserves the group, so every member a
        census sees is the guard's: SIGKILL the group again, which runs no
        handler and so starts no member, and observe again. Custody admits
        the members of the last census only.
        """
        if self.exit_census is None:
            return
        pgid = self.proc.pid

        def kill_group() -> None:
            with self.reap_signal_lock:
                # "missing" or "refused" (XNU EPERM: every member is exiting)
                # leaves nothing to kill; the next census observes that.
                action = _send_process_group_signal_action(pgid, fallback_kill_signal())
            if action.result == "sent":
                self.reserved_group_kills += 1

        for round_ in range(_RESERVED_GROUP_KILL_ROUNDS + 1):
            try:
                census = self.exit_census()
            except (KeyboardInterrupt, Exception) as exc:
                # The census is evidence, never a precondition: the reap goes
                # on, and so does the kill. No later signal can name the group.
                self.exit_census_error = f"{type(exc).__name__}: {exc}"
                if self.group_killed:
                    kill_group()
                return
            self.exit_census_samples = census
            if (
                not self.group_killed
                or round_ == _RESERVED_GROUP_KILL_ROUNDS
                or not any(
                    _sample_pgid(sample) == pgid and sample.pid != pgid
                    for sample in census.values()
                )
            ):
                return
            kill_group()
            time.sleep(_EXIT_PROBE_INTERVAL_S)

    def _internal_poll(self, *_args, **_kwargs):
        # Popen.__del__ and subprocess._cleanup call this during collection
        # and interpreter teardown, where it must never raise. A reaper
        # failure stays on poll() and wait() for the owner.
        return self.proc.returncode if self.done.is_set() else None

    def send_signal(self, sig):
        # Only used for a native POSIX Popen whose exit remains reserved by
        # WNOWAIT. Reaping and owned PID signaling cannot overlap.
        with self.reap_signal_lock:
            if self.error is not None:
                raise self.error
            if self.proc.returncode is not None:
                return
            try:
                os.kill(self.proc.pid, sig)
            except ProcessLookupError:
                return

    def poll(self):
        if self.error is not None:
            raise self.error
        return self.proc.returncode if self.done.is_set() else None

    def wait(self, timeout=None):
        if not self.done.wait(timeout):
            assert timeout is not None  # An unbounded Event.wait cannot expire.
            raise subprocess.TimeoutExpired(self.proc.args, timeout)
        return self.poll()


# The enforcer's signal: (whether it signalled, its report, if any).
RootSignal: TypeAlias = Callable[
    [str, float], tuple[bool, GuardTerminationReport | None]
]


def owned_root_group_signal(
    proc: Any,
    clock: ChildExecutionClock | None,
    child: GuardedChildProcess,
    *,
    terminate_job: Callable[[], None] | None = None,
    python_timeout_dump_wait_s: float | None = None,
) -> RootSignal | None:
    """The one signal whose target needs no observation, or None.

    On Windows it is the guard's Job. On POSIX it is the child's own process
    group: the child leads a new session from launch, so only its descendants
    can join that group, and while its ChildExecutionClock holds the child
    unreaped, its PID and so the group it leads cannot name another process.
    Each signal is sent under the lock that the reap also takes. SIGTERM goes
    first; SIGKILL follows the grace unless the reaper has reaped the root by
    then, when the group may no longer be this child's and observation must
    finish what remains.

    With ``python_timeout_dump_wait_s`` a timed-out Python child gets SIGABRT
    first: its faulthandler writes every thread's stack and the abort then
    ends the process. The guard waits for that exit, up to the guard's own
    termination budget, before SIGTERM; a fixed 0.5 s cut the dump short
    under load (a truncated "Fatal Python error: " in the 2026-11-15 batch
    48b31c5c4a).
    """
    if terminate_job is not None:

        def signal_job(_reason: str, _grace: float):
            if proc.poll() is not None:
                return False, None
            terminate_job()
            return True, None

        return signal_job
    pgid = child.pgid
    if (
        os.name != "posix"
        or clock is None
        or not clock.posix_reserved_wait
        or pgid is None
        or pgid != proc.pid
        or getattr(os, "killpg", None) is None
    ):
        return None

    def signal_group(reason: str, grace: float):
        started_at = _utc_timestamp()
        actions: list[GuardTerminationAction] = []
        diagnostic = python_timeout_dump_wait_s is not None and reason in {
            "timeout",
            "output_stalled",
        }
        with clock.reap_signal_lock:
            if clock.error is not None or proc.returncode is not None:
                return False, None
            if diagnostic:
                # The unreaped child reserves this PID even after exec or a
                # disabled handler. Abort is a fatal timeout signal, not a
                # harmless diagnostic request. Never send it to descendants:
                # the exit census kills them while the dead root still
                # reserves their group, which no later signal can name.
                clock.group_killed = True
                actions.append(
                    replace(
                        _send_pid_signal_action(proc.pid, signal.SIGABRT),
                        target_kind="owned_child_handle",
                    )
                )
            else:
                actions.append(_send_process_group_signal_action(pgid, signal.SIGTERM))
        if diagnostic:
            assert python_timeout_dump_wait_s is not None
            clock.done.wait(python_timeout_dump_wait_s)
            with clock.reap_signal_lock:
                if clock.error is None and proc.returncode is None:
                    actions.append(
                        _send_process_group_signal_action(pgid, signal.SIGTERM)
                    )
        clock.done.wait(grace)
        with clock.reap_signal_lock:
            if clock.error is None and proc.returncode is None:
                clock.group_killed = True
                actions.append(
                    _send_process_group_signal_action(pgid, fallback_kill_signal())
                )
        return True, GuardTerminationReport(
            reason=reason,
            started_at=started_at,
            completed_at=_utc_timestamp(),
            root_pid=proc.pid,
            root_pgid=pgid,
            root_sid=child.sid,
            grace_sec=grace,
            watched_pids=(),
            protected_pgids=(),
            escaped_pids=(),
            remaining_pgids=(),
            remaining_pids=(),
            actions=tuple(actions),
        )

    return signal_group


class PublishedClock:
    """The run loop's deadline clock, with its last reading for the enforcer.

    A reading may walk ``/proc``, which can block while the host stalls. Only
    the run loop pays for it. ``last`` adds the wall time since that reading,
    so a loop that stalls cannot hold the enforcer's deadline still.
    """

    def __init__(self, clock: Callable[[], float]) -> None:
        self._clock = clock
        self._reading = (clock(), time.perf_counter())

    def __call__(self) -> float:
        value = self._clock()
        self._reading = (value, time.perf_counter())
        return value

    def last(self) -> float:
        value, read_at = self._reading
        return value + time.perf_counter() - read_at


class OwnedTreeEnforcer:
    """Signal an owned child's tree without observing the host (HF-417).

    The run loop observes: it samples the tree, accounts memory, exports
    daemon custody and writes evidence, and each of those can block while the
    host stalls. On 2026-10-21 a guard with a 300 s deadline signalled its
    child at 2,270 s. This thread reads no process table and writes no file,
    so a blocked observation cannot delay it; it signals through
    ``owned_root_group_signal`` only.

    It is a backstop. Each reason (the deadline, a memory trip, an owner's
    cancellation) falls due ``slack`` after it arises, and again ``slack``
    after the run loop begins to signal for it; the thread signals a reason
    still due and undelivered. A healthy run loop delivers first and keeps
    its evidence (the Cargo interruption inventory it takes before it
    signals), and this thread stays idle. A run loop that reaches its own
    signal after this thread defers to it, so one tree is never signalled
    twice from stale observations. Without an identity-safe signal the
    enforcer is inert and the run loop alone enforces, as before.
    """

    def __init__(
        self,
        signal_root: RootSignal | None,
        *,
        slack: float,
        deadline: float | None = None,
        deadline_grace: float = 0.0,
        clock: Callable[[], float] = time.perf_counter,
    ) -> None:
        self._signal_root = signal_root
        self._slack = slack
        self._clock = clock
        self._lock = threading.Lock()
        self._wake = threading.Event()
        self._due: dict[str, tuple[float, float]] = {}
        self._delivered: set[str] = set()
        self._started: set[str] = set()
        self._enforced: list[str] = []
        self._reports: list[GuardTerminationReport] = []
        self._thread: threading.Thread | None = None
        self._stopped = False
        if signal_root is not None and deadline is not None:
            with self._lock:
                self._due["timeout"] = (deadline + slack, deadline_grace)
                self._start_locked()

    def request(self, reason: str, *, grace: float) -> None:
        """Make ``reason`` due after the slack unless the run loop delivers it."""
        if self._signal_root is None:
            return
        with self._lock:
            if (
                self._stopped
                or reason in self._delivered
                or reason in self._due
                or reason in self._started
            ):
                return
            self._due[reason] = (self._clock() + self._slack, grace)
            self._start_locked()
        self._wake.set()

    def begin(self, reason: str) -> bool:
        """The run loop will signal for ``reason``; False if this thread has.

        A reason still due waits another slack: the run loop's signal follows
        at once, and only a stall inside the run loop's own termination lets
        this thread act.
        """
        with self._lock:
            if reason in self._started:
                return False
            if reason in self._due:
                _, grace = self._due[reason]
                self._due[reason] = (self._clock() + self._slack, grace)
            return True

    def delivered(self, reason: str) -> None:
        """The run loop has signalled the tree for ``reason`` itself."""
        with self._lock:
            self._delivered.add(reason)
            self._due.pop(reason, None)

    def stop(self) -> tuple[tuple[str, ...], tuple[GuardTerminationReport, ...]]:
        """Stop enforcing; return the reasons this thread enforced, with reports."""
        with self._lock:
            self._stopped = True
            thread = self._thread
        self._wake.set()
        if thread is not None:
            # It never waits on observation: at most one grace remains.
            thread.join()
        with self._lock:
            return tuple(self._enforced), tuple(self._reports)

    def _start_locked(self) -> None:
        if self._thread is None:
            self._thread = threading.Thread(
                target=self._run, name="molt-guard-enforcer", daemon=True
            )
            self._thread.start()

    def _run(self) -> None:
        signal_root = self._signal_root
        assert signal_root is not None
        while True:
            reason: str | None = None
            grace = 0.0
            wait: float | None = None
            with self._lock:
                if self._stopped:
                    return
                now = self._clock()
                ready = [
                    (due, name) for name, (due, _) in self._due.items() if due <= now
                ]
                if ready:
                    _, reason = min(ready)
                    _, grace = self._due.pop(reason)
                    self._started.add(reason)
                else:
                    next_due = min((due for due, _ in self._due.values()), default=None)
                    wait = None if next_due is None else max(0.0, next_due - now)
                    self._wake.clear()
            if reason is None:
                self._wake.wait(wait)
                continue
            signalled, report = signal_root(reason, grace)
            with self._lock:
                if signalled:
                    self._enforced.append(reason)
                if report is not None:
                    self._reports.append(report)


def completed_enforcement_report(
    report: GuardTerminationReport,
    *,
    identities: Mapping[int, ProcessIdentity],
    sampler: Callable[[], Mapping[int, ProcessSample]],
    grace: float,
    root_reaped: bool,
) -> GuardTerminationReport:
    """Add the terminal observation the enforcer could not make itself.

    The enforcer signals without observing; closure accepts a signal only
    with a later observed exit of the same target. The run loop observes
    once the child has exited, when observation can no longer delay a signal.
    This is the one writer of terminal actions: a signal sent to the owned
    child handle ends when its sole reaper has reaped the root, whichever
    signal ended it (the abort, SIGTERM or SIGKILL).
    """
    groups = sorted(
        {
            action.target_id
            for action in report.actions
            if action.target_kind == "process_group"
        }
    )
    observations = tuple(
        _observe_termination_exit_action(
            "process_group", pgid, identities, sampler=sampler, grace=grace
        )
        for pgid in groups
    )
    if root_reaped and any(
        action.target_kind == "owned_child_handle" for action in report.actions
    ):
        observations += (
            _termination_action(
                target_kind="owned_child_handle",
                target_id=report.root_pid,
                signum=None,
                result="completed_or_missing",
            ),
        )
    return GuardTerminationReport(
        reason=report.reason,
        started_at=report.started_at,
        completed_at=_utc_timestamp(),
        root_pid=report.root_pid,
        root_pgid=report.root_pgid,
        root_sid=report.root_sid,
        grace_sec=report.grace_sec,
        watched_pids=report.watched_pids,
        protected_pgids=report.protected_pgids,
        escaped_pids=report.escaped_pids,
        remaining_pgids=report.remaining_pgids,
        remaining_pids=report.remaining_pids,
        actions=report.actions + observations,
    )


class StopRequestWatch:
    """Poll a stop request on a thread of its own (HF-417).

    An owner's cancellation callable may do I/O (a cancel file's existence),
    and an operator's signal is only recorded by a handler that runs Python
    on the guard thread. The run loop may be blocked observing the host or
    waiting for the adoption lock; neither waits for the other. The first
    request is latched for the run loop and handed to the enforcer.
    """

    def __init__(
        self,
        requested: Callable[[], bool],
        *,
        interval: float,
        on_request: Callable[[], None],
        name: str,
    ) -> None:
        self._requested = requested
        self._interval = interval
        self._on_request = on_request
        self._stopped = threading.Event()
        self._latched = threading.Event()
        self._error: BaseException | None = None
        self._thread = threading.Thread(target=self._run, name=name, daemon=True)
        self._thread.start()

    def requested(self) -> bool:
        """Whether the stop was requested; re-raises the callable's error."""
        if self._error is not None:
            raise self._error
        return self._latched.is_set()

    def stop(self) -> None:
        # Never joined: the owner's callable may block in I/O, and a late
        # answer after the run is ignored.
        self._stopped.set()

    def _run(self) -> None:
        try:
            while not self._stopped.is_set():
                if self._requested():
                    self._latched.set()
                    self._on_request()
                    return
                self._stopped.wait(self._interval)
        except BaseException as exc:
            self._error = exc


def _take_child_exit_usage(
    proc: subprocess.Popen[str] | subprocess.Popen[bytes],
) -> ChildExitResourceUsage | None:
    """Return the owned child's exit rusage once, from its sole reaper.

    Exit itself is observed through the handle (``poll``/``wait``) on every
    platform. Only ChildExecutionClock reaps with ``wait4``; a second raw
    ``wait4`` by PID would race it for the same exit status. A handle without
    a clock, or a platform without ``wait4`` rusage, has no usage evidence.
    """
    clock = getattr(proc, "_molt_child_clock", None)
    if clock is None:
        return None
    if clock.error is not None:
        raise clock.error
    if clock.done.is_set() and not clock.usage_consumed:
        clock.usage_consumed = True
        return clock.usage
    return None


def reserved_group_exit_census(
    pgid: int,
    sampler: Callable[[], Mapping[int, ProcessSample]],
) -> Mapping[int, ProcessSample]:
    """Observe the exited root's group while the caller holds the root unreaped.

    A census can only admit members a signal could reach. When the kernel
    finds the group absent (ESRCH) or refuses the group probe (EPERM: XNU
    answers it while every member exits or awaits its reap, so the exiting
    root alone refuses), no such member exists and the census is empty,
    without the cost of a process-table read. Otherwise ``sampler`` observes.
    """
    killpg = getattr(os, "killpg", None)
    if killpg is not None:
        try:
            killpg(pgid, 0)
        except (ProcessLookupError, PermissionError):
            return {}
        except OSError:
            pass
    return sampler()


def take_child_exit_census(
    proc: subprocess.Popen[str] | subprocess.Popen[bytes],
) -> tuple[Mapping[int, ProcessSample] | None, str | None]:
    """Return the owned child's pre-reap census and its error, once.

    Both are None for a handle without a clock, a clock without a census, a
    reap that is not yet published, or a census already taken.
    """
    clock = getattr(proc, "_molt_child_clock", None)
    if clock is None or not clock.done.is_set():
        return None, None
    census, error = clock.exit_census_samples, clock.exit_census_error
    clock.exit_census_samples = None
    clock.exit_census_error = None
    return census, error


def _set_env_gb_ceiling(
    env: MutableMapping[str, str], name: str, limit_kb: int
) -> None:
    limit_gb = limit_kb / (1024 * 1024)
    raw = env.get(name)
    if raw is not None and raw.strip():
        with contextlib.suppress(ValueError):
            parsed = float(raw)
            if parsed > 0:
                limit_gb = min(limit_gb, parsed)
    env[name] = f"{limit_gb:.6f}"


def _inject_guard_memory_contract_env(
    env: MutableMapping[str, str],
    *,
    max_rss_kb: int,
    child_rlimit_kb: int | None,
    max_total_rss_kb: int | None = None,
) -> None:
    if max_total_rss_kb is not None and max_total_rss_kb > 0:
        # The guarded tree's cap is the memory everything inside it may use;
        # a nested guard can only narrow its parent's slice.
        slice_bytes = max_total_rss_kb * 1024
        inherited = env.get(host_capacity.MEMORY_SLICE_ENV, "").strip()
        if inherited.isdigit() and int(inherited) > 0:
            slice_bytes = min(slice_bytes, int(inherited))
        env[host_capacity.MEMORY_SLICE_ENV] = str(slice_bytes)
    limit_candidates = [max_rss_kb]
    if child_rlimit_kb is not None and child_rlimit_kb > 0:
        limit_candidates.append(child_rlimit_kb)
    limit_kb = min(limit_candidates)
    # Availability is a raw host observation/override. Publishing this already
    # reserved process cap as availability makes a backend-prefixed child
    # reserve the same headroom again. The backend consumes the cap separately.
    _set_env_gb_ceiling(env, "MOLT_BACKEND_MAX_PROCESS_RSS_GB", limit_kb)


def _terminate_single_process_group(pgid: int, *, grace: float) -> bool:
    if pgid <= 0:
        return True
    if _process_model.is_windows_process_model():
        return _terminate_single_pid(pgid, grace=grace)
    if os.name != "posix" or pgid == os.getpgrp():
        return True
    samples = _process_model.sample_processes()
    identities = {
        sample.pid: process_identity(sample)
        for sample in _process_group_members(samples, pgid)
    }
    if not identities:
        return True
    action = _terminate_process_group_if_identities_match_action(
        pgid,
        identities,
        sampler=_process_model.sample_processes,
        grace=grace,
    )
    return action.result in {
        "completed_or_missing",
        "missing",
        "skipped_protected_group",
        "skipped_host_control_lineage",
        "skipped_host_control_plane",
        "skipped_identity_mismatch",
    }


def _terminate_single_pid(pid: int, *, grace: float) -> bool:
    if pid <= 0 or pid == os.getpid():
        return True
    samples = _process_model.sample_processes()
    sample = samples.get(pid)
    if sample is None:
        return True
    if _process_model.has_external_host_control_plane_lineage(
        samples,
        pid,
        current_pid=os.getpid(),
    ):
        return True
    if is_host_control_plane_process(sample):
        return True
    if _sample_pgid(sample) in _current_protected_process_group_ids(
        samples,
        owned_pids={pid},
    ):
        return True
    action = _terminate_pid_if_identity_action(
        pid,
        process_identity(sample),
        sampler=_process_model.sample_processes,
        grace=grace,
    )
    return action.result in {
        "completed_or_missing",
        "skipped_missing",
        "skipped_identity_mismatch",
        "skipped_host_control_lineage",
        "skipped_host_control_plane",
        "skipped_protected_group_member",
    }


_EXIT_PROBE_INTERVAL_S = 0.02
# Each round re-kills the reserved group and observes it again. One round
# drained the one survivor in 400 forking cancellations; three bound the reap.
_RESERVED_GROUP_KILL_ROUNDS = 3
# How long a SIGKILLed target may take to disappear before the guard reports it
# live. Independent of the caller's TERM grace: a zero grace means "kill now",
# not "the kernel tears the tree down in 20 ms". The probe stops at ESRCH, so a
# prompt exit costs one probe interval.
_KILL_EXIT_OBSERVATION_S = 2.0


def _observation_reports_absence(
    observe: Callable[[], bool | None], *, grace: float
) -> bool:
    """Observe until absence is proven or a positive grace window ends.

    ``observe`` returns True for proven absence, False for presence (keep
    observing) and None for an unknown target (stop: not proven). A window
    ends with an observation, so an exit at the deadline (an owned child's
    reap racing the window) is seen. A zero window observes nothing and
    reports not-proven, so the caller escalates.
    """
    if grace <= 0:
        return False
    deadline = time.monotonic() + grace
    while True:
        try:
            verdict = observe()
        except OSError:
            return False  # Unknown never establishes absence.
        if verdict is not False:
            return bool(verdict)
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return False
        time.sleep(min(_EXIT_PROBE_INTERVAL_S, remaining))


def _pid_exited_or_unobservable(pid: int, *, grace: float) -> bool:
    """Observe ``pid`` through the process model's liveness until it exits.

    An exited, unreaped child counts as exited. Windows asks the process
    object; signal 0 there is ``CTRL_C_EVENT``, never a probe.
    """
    return _observation_reports_absence(
        lambda: not _process_model.pid_alive(pid), grace=grace
    )


def _process_group_exited_or_unobservable(pgid: int, *, grace: float) -> bool:
    if _process_model.is_windows_process_model():
        return _pid_exited_or_unobservable(pgid, grace=grace)
    if getattr(os, "killpg", None) is None:
        return False

    def absence() -> bool | None:
        """Signal 0 to the group: ESRCH proves absence.

        EPERM proves presence, so the window keeps observing: XNU refuses
        every process-group signal while all members are exiting or wait for
        their reap, and the group vanishes only at that reap. Any other
        OSError leaves the group unknown.
        """
        try:
            os.killpg(pgid, 0)
        except ProcessLookupError:
            return True
        except PermissionError:
            return False
        except OSError:
            return None
        return False

    return _observation_reports_absence(absence, grace=grace)


def process_group_exited_or_unobservable(pgid: int, *, grace: float) -> bool:
    """Shared non-terminating process-group liveness probe after a scoped signal."""
    return _process_group_exited_or_unobservable(pgid, grace=grace)


def _signal_name(signum: int | None) -> str | None:
    if signum is None:
        return None
    with contextlib.suppress(ValueError):
        return signal.Signals(signum).name
    return None


def _termination_action(
    *,
    target_kind: str,
    target_id: int,
    signum: int | None,
    result: str,
    error: str | None = None,
) -> GuardTerminationAction:
    return GuardTerminationAction(
        target_kind=target_kind,
        target_id=target_id,
        signal=signum,
        signal_name=_signal_name(signum),
        result=result,
        error=error,
    )


def _send_pid_signal_action(pid: int, signum: int) -> GuardTerminationAction:
    try:
        os.kill(pid, signum)
    except ProcessLookupError:
        return _termination_action(
            target_kind="process",
            target_id=pid,
            signum=signum,
            result="missing",
        )
    except (PermissionError, OSError) as exc:
        return _termination_action(
            target_kind="process",
            target_id=pid,
            signum=signum,
            result="failed",
            error=str(exc),
        )
    return _termination_action(
        target_kind="process",
        target_id=pid,
        signum=signum,
        result="sent",
    )


def _send_process_group_signal_action(
    pgid: int,
    signum: int,
) -> GuardTerminationAction:
    """Signal one process group; ``refused`` when no member accepted it.

    EPERM means the kernel delivered the signal to no member. XNU answers it
    for a group whose members are all exiting or wait for their reap, as
    well as for members this process may not signal. Only a later
    observation of the group decides which, so ``refused`` resolves like
    ``sent``: by an observed exit, never by itself.
    """
    killpg = getattr(os, "killpg", None)
    if killpg is None:
        return _termination_action(
            target_kind="process_group",
            target_id=pgid,
            signum=signum,
            result="failed",
            error="host has no POSIX process-group signal capability",
        )
    try:
        killpg(pgid, signum)
    except ProcessLookupError:
        return _termination_action(
            target_kind="process_group",
            target_id=pgid,
            signum=signum,
            result="missing",
        )
    except PermissionError:
        return _termination_action(
            target_kind="process_group",
            target_id=pgid,
            signum=signum,
            result="refused",
        )
    except OSError as exc:
        return _termination_action(
            target_kind="process_group",
            target_id=pgid,
            signum=signum,
            result="failed",
            error=str(exc),
        )
    return _termination_action(
        target_kind="process_group",
        target_id=pgid,
        signum=signum,
        result="sent",
    )


def _send_pid_signal_if_identity_action(
    pid: int,
    identity: ProcessIdentity | None,
    signum: int,
    *,
    sampler: Callable[[], Mapping[int, ProcessSample]],
) -> GuardTerminationAction:
    if identity is None:
        return _termination_action(
            target_kind="process",
            target_id=pid,
            signum=signum,
            result="skipped_missing_identity",
        )
    if not process_identity_has_creation_marker(identity):
        return _termination_action(
            target_kind="process",
            target_id=pid,
            signum=signum,
            result="skipped_ambiguous_identity",
        )
    try:
        samples = sampler()
    except (KeyboardInterrupt, Exception) as exc:
        return _termination_action(
            target_kind="process",
            target_id=pid,
            signum=signum,
            result="skipped_sampler_failure",
            error=str(exc),
        )
    sample = samples.get(pid)
    if sample is None:
        return _termination_action(
            target_kind="process",
            target_id=pid,
            signum=signum,
            result="missing",
        )
    if process_identity(sample) != identity:
        return _termination_action(
            target_kind="process",
            target_id=pid,
            signum=signum,
            result="skipped_identity_mismatch",
        )
    if is_host_control_plane_process(sample):
        return _termination_action(
            target_kind="process",
            target_id=pid,
            signum=signum,
            result="skipped_host_control_plane",
        )
    if _process_model.has_external_host_control_plane_lineage(
        samples,
        pid,
        current_pid=os.getpid(),
        owned_pids={pid},
    ):
        return _termination_action(
            target_kind="process",
            target_id=pid,
            signum=signum,
            result="skipped_host_control_lineage",
        )
    if _sample_pgid(sample) in _current_protected_process_group_ids(
        samples,
        owned_pids={pid},
    ):
        return _termination_action(
            target_kind="process",
            target_id=pid,
            signum=signum,
            result="skipped_protected_group_member",
        )
    return _send_pid_signal_action(pid, signum)


def _send_process_group_signal_if_identities_match_action(
    pgid: int,
    identities: Mapping[int, ProcessIdentity],
    signum: int,
    *,
    sampler: Callable[[], Mapping[int, ProcessSample]],
) -> GuardTerminationAction:
    try:
        samples = sampler()
    except (KeyboardInterrupt, Exception) as exc:
        return _termination_action(
            target_kind="process_group",
            target_id=pgid,
            signum=signum,
            result="skipped_sampler_failure",
            error=str(exc),
        )
    protected_pgids = _current_protected_process_group_ids(
        samples,
        owned_pids=set(identities),
    )
    if pgid in protected_pgids:
        return _termination_action(
            target_kind="process_group",
            target_id=pgid,
            signum=signum,
            result="skipped_protected_group",
        )
    members = _process_group_members(samples, pgid)
    if not members:
        return _termination_action(
            target_kind="process_group",
            target_id=pgid,
            signum=signum,
            result="missing",
        )
    for sample in members:
        identity = identities.get(sample.pid)
        if (
            identity is None
            or not process_identity_has_creation_marker(identity)
            or process_identity(sample) != identity
        ):
            return _termination_action(
                target_kind="process_group",
                target_id=pgid,
                signum=signum,
                result="skipped_identity_mismatch",
            )
        if is_host_control_plane_process(sample):
            return _termination_action(
                target_kind="process_group",
                target_id=pgid,
                signum=signum,
                result="skipped_host_control_plane",
            )
        if _process_model.has_external_host_control_plane_lineage(
            samples,
            sample.pid,
            current_pid=os.getpid(),
            owned_pids=identities.keys(),
        ):
            return _termination_action(
                target_kind="process_group",
                target_id=pgid,
                signum=signum,
                result="skipped_host_control_lineage",
            )
    return _send_process_group_signal_action(pgid, signum)


def _terminate_process_group_if_identities_match_action(
    pgid: int,
    identities: Mapping[int, ProcessIdentity],
    *,
    sampler: Callable[[], Mapping[int, ProcessSample]],
    grace: float,
) -> GuardTerminationAction:
    action = _send_process_group_signal_if_identities_match_action(
        pgid,
        identities,
        signal.SIGTERM,
        sampler=sampler,
    )
    if action.result not in {"sent", "refused"}:
        return action
    terminated = _process_group_exited_or_unobservable(pgid, grace=grace)
    return _termination_action(
        target_kind="process_group",
        target_id=pgid,
        signum=signal.SIGTERM,
        result="completed_or_missing" if terminated else "still_live",
    )


def _process_group_members(
    samples: Mapping[int, ProcessSample],
    pgid: int,
) -> tuple[ProcessSample, ...]:
    return tuple(sample for sample in samples.values() if _sample_pgid(sample) == pgid)


def _observe_termination_exit_action(
    target_kind: str,
    target_id: int,
    identities: Mapping[int, ProcessIdentity],
    *,
    sampler: Callable[[], Mapping[int, ProcessSample]],
    grace: float,
) -> GuardTerminationAction:
    """Observe terminal absence after identity-checked escalation; never signal.

    An empty sample alone cannot prove exit. Keep a distinct terminal action
    only when both the kernel probe and a subsequent sample establish absence.
    Live or reused identities remain unresolved, even if the kernel probe raced
    with their publication. The caller retains every earlier custody failure.
    """
    if target_kind not in {"process", "process_group"}:
        return _termination_action(
            target_kind=target_kind,
            target_id=target_id,
            signum=None,
            result="skipped_unsupported_target_kind",
        )
    probe = (
        _process_group_exited_or_unobservable
        if target_kind == "process_group"
        else _pid_exited_or_unobservable
    )
    try:
        exited = probe(target_id, grace=max(0.02, grace))
    except (KeyboardInterrupt, Exception) as exc:
        return _termination_action(
            target_kind=target_kind,
            target_id=target_id,
            signum=None,
            result="failed",
            error=f"terminal liveness observation: {exc}",
        )
    try:
        samples = sampler()
    except (KeyboardInterrupt, Exception) as exc:
        return _termination_action(
            target_kind=target_kind,
            target_id=target_id,
            signum=None,
            result="skipped_sampler_failure",
            error=str(exc),
        )
    members = (
        _process_group_members(samples, target_id)
        if target_kind == "process_group"
        else (samples[target_id],)
        if target_id in samples
        else ()
    )
    identity_mismatch = any(
        (identity := identities.get(sample.pid)) is None
        or not process_identity_has_creation_marker(identity)
        or process_identity(sample) != identity
        for sample in members
    )
    return _termination_action(
        target_kind=target_kind,
        target_id=target_id,
        signum=None,
        result=(
            "skipped_identity_mismatch"
            if identity_mismatch
            else "exited"
            if exited and not members
            else "still_live"
        ),
    )


def _process_group_is_fully_owned(
    samples: Mapping[int, ProcessSample],
    pgid: int,
    *,
    owned_pids: set[int],
    protected_pgids: AbcSet[int],
) -> bool:
    if pgid <= 0 or pgid in protected_pgids:
        return False
    members = _process_group_members(samples, pgid)
    return bool(members) and all(sample.pid in owned_pids for sample in members)


def terminate_watched_processes(
    root_pid: int,
    *,
    samples: Mapping[int, ProcessSample] | None = None,
    watched: set[int] | None = None,
    tracker: ProcessTreeTracker | None = None,
    expected_identities: Mapping[int, ProcessIdentity] | None = None,
    grace: float = 0.25,
    root_owned: bool = False,
    root_reaped: bool = False,
    reason: str = "terminate_watched_processes",
    sampler: Callable[[], Mapping[int, ProcessSample]] | None = None,
) -> GuardTerminationReport:
    """Terminate only identity-bound live members of the guarded tree.

    ``root_reaped`` must come from the caller's owned child handle, never from
    a missing sampler row. It grants no descendant or process-group ownership.
    """
    if sampler is None:
        sampler = _process_model.sample_processes
    started_at = _utc_timestamp()
    actions: list[GuardTerminationAction] = []

    def record_escalation(
        action: GuardTerminationAction,
        identities: Mapping[int, ProcessIdentity],
        remaining: set[int],
    ) -> None:
        actions.append(action)
        if action.result not in {"sent", "refused", "missing"}:
            return
        terminal = _observe_termination_exit_action(
            action.target_kind,
            action.target_id,
            identities,
            sampler=sampler,
            grace=(
                max(grace, _KILL_EXIT_OBSERVATION_S)
                if action.signal == fallback_kill_signal()
                else grace
            ),
        )
        actions.append(terminal)
        if terminal.result == "exited":
            remaining.discard(action.target_id)

    def finish(
        *,
        root_pgid: int | None = None,
        root_sid: int | None = None,
        watched_pids: set[int] | None = None,
        protected_pgids: AbcSet[int] | None = None,
        escaped_pids: set[int] | None = None,
        remaining_pgids: set[int] | None = None,
        remaining_pids: set[int] | None = None,
        finish_reason: str | None = None,
    ) -> GuardTerminationReport:
        return GuardTerminationReport(
            reason=reason if finish_reason is None else finish_reason,
            started_at=started_at,
            completed_at=_utc_timestamp(),
            root_pid=root_pid,
            root_pgid=root_pgid,
            root_sid=root_sid,
            grace_sec=grace,
            watched_pids=tuple(sorted(watched_pids or ())),
            protected_pgids=tuple(sorted(protected_pgids or ())),
            escaped_pids=tuple(sorted(escaped_pids or ())),
            remaining_pgids=tuple(sorted(remaining_pgids or ())),
            remaining_pids=tuple(sorted(remaining_pids or ())),
            actions=tuple(actions),
        )

    if root_pid <= 0:
        actions.append(
            _termination_action(
                target_kind="process",
                target_id=root_pid,
                signum=None,
                result="skipped_invalid_pid",
            )
        )
        return finish(finish_reason="invalid_root_pid")
    if _process_model.is_windows_process_model():
        observed_samples = sampler() if samples is None else samples
        observed = (
            watched
            if watched is not None
            else watched_pids(observed_samples, root_pid, tracker=tracker)
        )
        if len(observed) > MAX_TERMINATION_PID_FANOUT:
            actions.append(
                _termination_action(
                    target_kind="process_tree",
                    target_id=root_pid,
                    signum=None,
                    result="skipped_ambiguous_fanout",
                    error=(
                        f"refusing to signal {len(observed)} tracked PIDs; "
                        f"safe ceiling is {MAX_TERMINATION_PID_FANOUT}"
                    ),
                )
            )
            return finish(
                watched_pids=set(observed),
                finish_reason="windows_pid_tree_ambiguous_fanout",
            )
        if expected_identities is not None:
            custody_identities = dict(expected_identities)
        elif tracker is not None:
            custody_identities = tracker.custody_identities(set(observed) | {root_pid})
        else:
            custody_identities = {
                pid: process_identity(sample)
                for pid, sample in observed_samples.items()
                if pid in observed or pid == root_pid
            }
        identity_owned_pids: set[int] = set()
        for pid in sorted(set(observed) | {root_pid}):
            sample = observed_samples.get(pid)
            identity = custody_identities.get(pid)
            if sample is None or identity is None:
                result = "skipped_missing_identity"
            elif not process_identity_has_creation_marker(identity):
                result = "skipped_ambiguous_identity"
            elif process_identity(sample) != identity:
                result = "skipped_identity_mismatch"
            else:
                identity_owned_pids.add(pid)
                continue
            actions.append(
                _termination_action(
                    target_kind="process",
                    target_id=pid,
                    signum=None,
                    result=result,
                )
            )
        protected_pgids = _current_protected_process_group_ids(
            observed_samples,
            owned_pids=identity_owned_pids,
        )
        owned_pids = _filter_protected_watched_pids(
            observed_samples,
            set(observed) & identity_owned_pids,
        )
        root_sample = observed_samples.get(root_pid)
        root_group_pgid = None if root_sample is None else _sample_pgid(root_sample)
        if root_pid in identity_owned_pids and _root_pid_is_kill_eligible(
            observed_samples,
            root_pid,
            protected_pgids=protected_pgids,
            root_owned=root_owned,
        ):
            owned_pids.add(root_pid)
        elif root_pid in identity_owned_pids:
            if root_pid == os.getpid():
                result = "skipped_guard_process"
            elif root_sample is None:
                result = "skipped_missing_identity"
            elif root_sample is not None and is_host_control_plane_process(root_sample):
                result = "skipped_host_control_plane"
            elif (
                root_sample is not None
                and _process_model.has_external_host_control_plane_lineage(
                    observed_samples,
                    root_pid,
                    current_pid=os.getpid(),
                    owned_pids={root_pid} if root_owned else (),
                )
            ):
                result = "skipped_host_control_lineage"
            elif (
                root_sample is not None and _sample_pgid(root_sample) in protected_pgids
            ):
                result = "skipped_protected_root_group"
            else:
                result = "skipped_unowned_root_pid"
            actions.append(
                _termination_action(
                    target_kind="process",
                    target_id=root_pid,
                    signum=None,
                    result=result,
                )
            )
        identity_sampler = sampler
        remaining_pids: set[int] = set()
        for pid in sorted(owned_pids, reverse=True):
            if pid <= 0:
                continue
            if pid == os.getpid():
                actions.append(
                    _termination_action(
                        target_kind="process",
                        target_id=pid,
                        signum=signal.SIGTERM,
                        result="skipped_guard_process",
                    )
                )
                continue
            sample = observed_samples.get(pid)
            if sample is not None and is_host_control_plane_process(sample):
                actions.append(
                    _termination_action(
                        target_kind="process",
                        target_id=pid,
                        signum=signal.SIGTERM,
                        result="skipped_host_control_plane",
                    )
                )
                continue
            if sample is not None and _sample_pgid(sample) in protected_pgids:
                actions.append(
                    _termination_action(
                        target_kind="process",
                        target_id=pid,
                        signum=signal.SIGTERM,
                        result="skipped_protected_group_member",
                    )
                )
                continue
            identity = custody_identities.get(pid)
            if identity is None:
                actions.append(
                    _termination_action(
                        target_kind="process",
                        target_id=pid,
                        signum=signal.SIGTERM,
                        result="skipped_missing_identity",
                    )
                )
                continue
            action = _terminate_pid_if_identity_action(
                pid,
                identity,
                sampler=identity_sampler,
                grace=grace,
            )
            actions.append(action)
            if action.result == "still_live":
                remaining_pids.add(pid)
        for pid in sorted(remaining_pids, reverse=True):
            identity = custody_identities.get(pid)
            actions.append(
                _send_pid_signal_if_identity_action(
                    pid,
                    identity,
                    fallback_kill_signal(),
                    sampler=identity_sampler,
                )
            )
        return finish(
            root_pgid=root_group_pgid,
            watched_pids=owned_pids,
            protected_pgids=_reported_protected_groups(
                observed_samples,
                identity_owned_pids,
                root_pgid=root_group_pgid,
                protected_pgids=protected_pgids,
            ),
            remaining_pids=remaining_pids,
            finish_reason="windows_pid_tree",
        )
    if os.name != "posix":
        actions.append(_send_pid_signal_action(root_pid, signal.SIGTERM))
        time.sleep(max(0.0, grace))
        actions.append(_send_pid_signal_action(root_pid, fallback_kill_signal()))
        return finish(
            watched_pids={root_pid},
            remaining_pids={root_pid},
            finish_reason="non_posix_root_pid",
        )
    observed_samples = sampler() if samples is None else samples
    observed = (
        watched
        if watched is not None
        else watched_pids(observed_samples, root_pid, tracker=tracker)
    )
    if expected_identities is not None:
        observed_identities = dict(expected_identities)
    elif tracker is not None:
        observed_identities = tracker.custody_identities(set(observed) | {root_pid})
    else:
        observed_identities = {
            pid: process_identity(sample)
            for pid, sample in observed_samples.items()
            if pid in observed or pid == root_pid
        }
    reaped_root_absent = root_owned and root_reaped and root_pid not in observed_samples
    identity_candidates = set(observed) | {root_pid}
    if reaped_root_absent:
        identity_candidates.discard(root_pid)
        actions.append(
            _termination_action(
                target_kind="process",
                target_id=root_pid,
                signum=None,
                result="reaped",
            )
        )
    identity_owned_pids = {
        pid
        for pid in identity_candidates
        if (sample := observed_samples.get(pid)) is not None
        and (identity := observed_identities.get(pid)) is not None
        and process_identity_has_creation_marker(identity)
        and process_identity(sample) == identity
    }
    for pid in sorted(identity_candidates - identity_owned_pids):
        actions.append(
            _termination_action(
                target_kind="process",
                target_id=pid,
                signum=None,
                result=(
                    "skipped_missing_identity"
                    if observed_identities.get(pid) is None
                    else (
                        "skipped_ambiguous_identity"
                        if not process_identity_has_creation_marker(
                            observed_identities[pid]
                        )
                        else "skipped_identity_mismatch"
                    )
                ),
            )
        )
    observed &= identity_owned_pids
    protected_pgids = _current_protected_process_group_ids(
        observed_samples,
        owned_pids=identity_owned_pids,
    )
    root_sample = observed_samples.get(root_pid)
    root_group_pgid = (
        _sample_pgid(root_sample)
        if root_sample is not None
        else root_pid
        if reaped_root_absent
        else _safe_getpgid(root_pid) or root_pid
    )
    # A reaped PID may already name a different process. Do not query that
    # replacement for the owned child's original session/group metadata.
    root_sid = None if reaped_root_absent else _safe_getsid(root_pid)
    observed = _filter_protected_watched_pids(observed_samples, set(observed))
    pids: set[int] = set()
    if root_pid in identity_owned_pids and _root_pid_is_kill_eligible(
        observed_samples,
        root_pid,
        protected_pgids=protected_pgids,
        root_owned=root_owned,
    ):
        pids.add(root_pid)
    elif not reaped_root_absent or root_group_pgid in protected_pgids:
        actions.append(
            _termination_action(
                target_kind="process_group",
                target_id=root_group_pgid,
                signum=None,
                result="skipped_protected_root_group",
            )
        )
    escaped_pids: set[int] = set()
    for pid in observed:
        if pid <= 0:
            continue
        sample = observed_samples.get(pid)
        pids.add(pid)
        if sample is not None:
            sample_pgid = _sample_pgid(sample)
            if sample_pgid in protected_pgids:
                pids.discard(pid)
                actions.append(
                    _termination_action(
                        target_kind="process",
                        target_id=pid,
                        signum=None,
                        result="skipped_protected_group_member",
                    )
                )
                continue
            if sample_pgid != root_group_pgid:
                escaped_pids.add(pid)
    remaining_pgids: set[int] = set()
    root_group_fully_owned = _process_group_is_fully_owned(
        observed_samples,
        root_group_pgid,
        owned_pids=pids,
        protected_pgids=protected_pgids,
    )
    if root_group_fully_owned:
        action = _terminate_process_group_if_identities_match_action(
            root_group_pgid,
            observed_identities,
            sampler=sampler,
            grace=grace,
        )
        actions.append(action)
        if action.result == "still_live":
            remaining_pgids.add(root_group_pgid)
    elif root_group_pgid not in protected_pgids and root_group_pgid > 0:
        actions.append(
            _termination_action(
                target_kind="process_group",
                target_id=root_group_pgid,
                signum=None,
                result=(
                    "missing"
                    if reaped_root_absent
                    and not _process_group_members(observed_samples, root_group_pgid)
                    else "skipped_not_fully_owned"
                ),
            )
        )
    individual_pids = set(escaped_pids)
    if not root_group_fully_owned:
        individual_pids.update(pids)
    remaining_pids: set[int] = set()
    for pid in sorted(individual_pids):
        if pid == os.getpid():
            actions.append(
                _termination_action(
                    target_kind="process",
                    target_id=pid,
                    signum=signal.SIGTERM,
                    result="skipped_guard_process",
                )
            )
            continue
        identity = observed_identities.get(pid)
        if identity is None:
            actions.append(
                _termination_action(
                    target_kind="process",
                    target_id=pid,
                    signum=signal.SIGTERM,
                    result="skipped_missing_identity",
                )
            )
            continue
        action = _terminate_pid_if_identity_action(
            pid,
            identity,
            sampler=sampler,
            grace=grace,
        )
        actions.append(action)
        if action.result == "still_live":
            remaining_pids.add(pid)
    for pgid in sorted(remaining_pgids):
        record_escalation(
            _send_process_group_signal_if_identities_match_action(
                pgid,
                observed_identities,
                signal.SIGKILL,
                sampler=sampler,
            ),
            observed_identities,
            remaining_pgids,
        )
    for pid in sorted(remaining_pids):
        if pid == os.getpid():
            actions.append(
                _termination_action(
                    target_kind="process",
                    target_id=pid,
                    signum=signal.SIGKILL,
                    result="skipped_guard_process",
                )
            )
            continue
        record_escalation(
            _send_pid_signal_if_identity_action(
                pid,
                observed_identities.get(pid),
                signal.SIGKILL,
                sampler=sampler,
            ),
            observed_identities,
            remaining_pids,
        )
    return finish(
        root_pgid=root_group_pgid,
        root_sid=root_sid,
        watched_pids=set(observed),
        protected_pgids=_reported_protected_groups(
            observed_samples,
            identity_owned_pids,
            root_pgid=root_group_pgid,
            protected_pgids=protected_pgids,
        ),
        escaped_pids=escaped_pids,
        remaining_pgids=remaining_pgids,
        remaining_pids=remaining_pids,
    )


def cleanup_tracked_orphans(
    root_pid: int,
    *,
    tracker: ProcessTreeTracker,
    sampler: Callable[[], Mapping[int, ProcessSample]] | None = None,
    samples: Mapping[int, ProcessSample] | None = None,
    remembered_samples: Mapping[int, ProcessSample] | None = None,
    remembered_watched: set[int] | None = None,
    grace: float = 0.25,
    root_reaped: bool = False,
) -> GuardOrphanCleanupResult:
    """Terminate descendants still alive after the guarded root process exits.

    ``samples`` is an observation the caller took after the root's exit; None
    samples afresh. Every signal still re-samples to prove its target.
    """

    if root_pid <= 0:
        return GuardOrphanCleanupResult()
    if sampler is None:
        sampler = _process_model.sample_processes
    sampler_failure: BaseException | None = None
    if samples is None:
        try:
            samples = sampler()
        except (KeyboardInterrupt, Exception) as exc:
            sampler_failure = exc
            if remembered_watched is None:
                raise
            samples = {} if remembered_samples is None else remembered_samples
    observed = tracker.update(samples)
    if not observed and remembered_watched is not None:
        observed = set(remembered_watched)
    expected_identities = tracker.custody_identities(observed)
    watched = _filter_protected_watched_pids(samples, observed)
    live_pgids: set[int] = set()
    for pid in watched:
        sample = samples.get(pid)
        if sample is None:
            continue
        live_pgids.add(sample.pgid if sample.pgid is not None else sample.pid)
    if not live_pgids and not watched:
        if sampler_failure is not None:
            raise sampler_failure
        return GuardOrphanCleanupResult()
    report = terminate_watched_processes(
        root_pid,
        samples=samples,
        watched=watched,
        tracker=tracker,
        expected_identities=expected_identities,
        grace=grace,
        reason="tracked_orphan_cleanup",
        sampler=sampler,
        root_owned=True,
        root_reaped=root_reaped,
    )
    if sampler_failure is not None:
        raise sampler_failure
    if report.reason == "windows_pid_tree_ambiguous_fanout":
        return GuardOrphanCleanupResult(termination_reports=(report,))
    group_members: dict[int, set[int]] = {}
    for pid in watched:
        sample = samples.get(pid)
        if sample is not None:
            group_members.setdefault(_sample_pgid(sample), set()).add(pid)
    completed_groups = _fully_completed_process_groups(group_members, report)
    return GuardOrphanCleanupResult(
        process_groups=tuple(sorted(completed_groups & live_pgids)),
        termination_reports=() if report is None else (report,),
    )


def _fully_completed_process_groups(
    group_members: Mapping[int, set[int]],
    report: GuardTerminationReport,
) -> set[int]:
    """Return only groups whose complete detected membership was terminated."""

    (disposition,) = termination_report_dispositions((report,))
    completed_processes = {
        pid for kind, pid in disposition.completed_targets if kind == "process"
    }
    completed_groups = {
        pgid for kind, pgid in disposition.completed_targets if kind == "process_group"
    }
    completed_groups.update(
        pgid
        for pgid, members in group_members.items()
        if members and members <= completed_processes
    )
    completed_groups.difference_update(
        pgid
        for pgid, members in group_members.items()
        if any(
            (action.target_kind == "process_group" and action.target_id == pgid)
            or (
                action.target_kind in {"process", "owned_child_handle"}
                and action.target_id in members
            )
            or action.target_kind
            not in {"process", "owned_child_handle", "process_group"}
            for action in disposition.incomplete_actions
        )
    )
    return completed_groups


def _live_process_group_ids(samples: Mapping[int, ProcessSample]) -> frozenset[int]:
    return frozenset(
        pgid
        for sample in samples.values()
        for pgid in (_sample_pgid(sample),)
        if pgid > 0
    )


def _repo_scoped_post_baseline_orphan_groups(
    samples: Mapping[int, ProcessSample],
    *,
    baseline_pgids: frozenset[int],
    owned_pids: set[int],
) -> tuple[Any, ...]:
    from tools import process_sentinel

    candidates = {
        group.pgid: group
        for group in process_sentinel.process_groups(
            samples,
            root=ROOT,
            self_pid=os.getpid(),
            self_pgid=_safe_getpgrp(),
            owned_pids=set(owned_pids),
        )
        if group.pgid not in baseline_pgids
    }
    eligible_pgids: set[int] = set()
    eligible_pids: set[int] = set()
    changed = True
    while changed:
        changed = False
        for pgid, group in candidates.items():
            if pgid in eligible_pgids:
                continue
            parents = {pid for pid in group.external_parent_pids if pid > 0}
            if not parents:
                continue
            if all(
                parent == 1 or parent in owned_pids or parent in eligible_pids
                for parent in parents
            ):
                eligible_pgids.add(pgid)
                eligible_pids.update(group.pids)
                changed = True
    return tuple(candidates[pgid] for pgid in sorted(eligible_pgids))


def _terminate_pid_if_identity_action(
    pid: int,
    identity: ProcessIdentity,
    *,
    sampler: Callable[[], Mapping[int, ProcessSample]],
    grace: float,
) -> GuardTerminationAction:
    action = _send_pid_signal_if_identity_action(
        pid,
        identity,
        signal.SIGTERM,
        sampler=sampler,
    )
    if action.result != "sent":
        return action
    terminated = _pid_exited_or_unobservable(pid, grace=grace)
    return _termination_action(
        target_kind="process",
        target_id=pid,
        signum=signal.SIGTERM,
        result="completed_or_missing" if terminated else "still_live",
    )


def terminate_verified_pid(
    pid: int,
    identity: ProcessIdentity,
    *,
    sampler: Callable[
        [], Mapping[int, ProcessSample]
    ] = _process_model.sample_processes,
    grace: float = 0.25,
) -> tuple[GuardTerminationAction, ...]:
    """Terminate one PID only through the shared identity/custody gate.

    Callers may capture ``identity`` from a previous trusted snapshot, but every
    signal is sent only after a fresh sampler pass proves that the PID still has
    the same identity and is outside host-control-plane/protected groups.
    """

    actions: list[GuardTerminationAction] = [
        _terminate_pid_if_identity_action(
            pid,
            identity,
            sampler=sampler,
            grace=grace,
        )
    ]
    if actions[0].result == "still_live":
        actions.append(
            _send_pid_signal_if_identity_action(
                pid,
                identity,
                fallback_kill_signal(),
                sampler=sampler,
            )
        )
    return tuple(actions)


def _repo_scoped_orphan_cleanup_report(
    group: Any,
    *,
    fresh_samples: Mapping[int, ProcessSample],
    actions: Sequence[GuardTerminationAction],
    grace: float,
    started_at: str,
) -> GuardTerminationReport:
    remaining_pids = {
        action.target_id
        for action in actions
        if action.target_kind == "process" and action.result == "still_live"
    }
    root_pid = group.samples[0].pid if group.samples else group.pgid
    return GuardTerminationReport(
        reason="repo_scoped_orphan_cleanup",
        started_at=started_at,
        completed_at=_utc_timestamp(),
        root_pid=root_pid,
        root_pgid=group.pgid,
        root_sid=None,
        grace_sec=grace,
        watched_pids=tuple(sorted(sample.pid for sample in group.samples)),
        protected_pgids=tuple(
            sorted(
                _reported_protected_groups(
                    fresh_samples,
                    [sample.pid for sample in group.samples],
                    root_pgid=group.pgid,
                    protected_pgids=_current_protected_process_group_ids(fresh_samples),
                )
            )
        ),
        escaped_pids=(),
        remaining_pgids=(group.pgid,) if remaining_pids else (),
        remaining_pids=tuple(sorted(remaining_pids)),
        actions=tuple(actions),
    )


def cleanup_repo_scoped_orphans_since_baseline(
    *,
    baseline_pgids: frozenset[int],
    tracker: ProcessTreeTracker,
    sampler: Callable[
        [], Mapping[int, ProcessSample]
    ] = _process_model.sample_processes,
    samples: Mapping[int, ProcessSample] | None = None,
    grace: float = 0.25,
) -> GuardOrphanCleanupResult:
    """Terminate newly orphaned groups proven to belong to this guard's tree.

    ``samples`` is an observation the caller took after the root's exit and
    after its last signal; None samples afresh. Each group is re-sampled
    before it is signalled.
    """

    if os.name != "posix":
        return GuardOrphanCleanupResult()

    if samples is None:
        samples = sampler()
    owned_pids = _filter_protected_watched_pids(samples, tracker.update(samples))
    if not owned_pids:
        return GuardOrphanCleanupResult()
    groups = _repo_scoped_post_baseline_orphan_groups(
        samples,
        baseline_pgids=baseline_pgids,
        owned_pids=set(owned_pids),
    )
    terminated: list[int] = []
    reports: list[GuardTerminationReport] = []
    for group in groups:
        fresh_samples = sampler()
        fresh_owned_pids = _filter_protected_watched_pids(
            fresh_samples,
            tracker.update(fresh_samples),
        )
        fresh_groups = {
            fresh_group.pgid: fresh_group
            for fresh_group in _repo_scoped_post_baseline_orphan_groups(
                fresh_samples,
                baseline_pgids=baseline_pgids,
                owned_pids=set(fresh_owned_pids),
            )
        }
        fresh_group = fresh_groups.get(group.pgid)
        if fresh_group is None:
            continue
        actions: list[GuardTerminationAction] = []
        started_at = _utc_timestamp()
        for sample in fresh_group.samples:
            actions.append(
                _terminate_pid_if_identity_action(
                    sample.pid,
                    process_identity(sample),
                    sampler=sampler,
                    grace=grace,
                )
            )
        report = _repo_scoped_orphan_cleanup_report(
            fresh_group,
            fresh_samples=fresh_samples,
            actions=actions,
            grace=grace,
            started_at=started_at,
        )
        if fresh_group.pgid in _fully_completed_process_groups(
            {fresh_group.pgid: {sample.pid for sample in fresh_group.samples}},
            report,
        ):
            terminated.append(fresh_group.pgid)
        if actions:
            reports.append(report)
    return GuardOrphanCleanupResult(
        process_groups=tuple(sorted(terminated)),
        termination_reports=tuple(reports),
    )


def _terminate_process_group(pid: int) -> None:
    terminate_watched_processes(pid, grace=5.0, root_owned=True)


def _safe_getpgrp() -> int | None:
    if os.name != "posix":
        return None
    try:
        return os.getpgrp()
    except OSError:
        return None


def _safe_getpgid(pid: int) -> int | None:
    if os.name != "posix":
        return None
    try:
        return os.getpgid(pid)
    except OSError:
        return None


def _safe_getsid(pid: int) -> int | None:
    if os.name != "posix":
        return None
    try:
        return os.getsid(pid)
    except OSError:
        return None
